// Tool Health: every tool the planes called, sortable by calls, errors, timeouts, and latency.
import clsx from "clsx";
import { ArrowDown, ArrowUp, Wrench } from "lucide-react";
import { useState } from "react";
import type { Telemetry, ToolMetrics } from "@/api/types";
import { duration } from "@/lib/format";
import { PLANE } from "@/lib/words";
import { Empty, PlaneDot } from "@/components/ui";

type Key = "name" | "calls" | "errorPct" | "timeoutPct" | "p50Ms" | "p95Ms" | "maxMs";

const COLS: [Key, string][] = [
  ["calls", "调用"],
  ["errorPct", "错误率"],
  ["timeoutPct", "超时率"],
  ["p50Ms", "P50"],
  ["p95Ms", "P95"],
  ["maxMs", "最大"],
];

export function ToolHealth({ t }: { t: Telemetry }) {
  const [key, setKey] = useState<Key>("calls");
  const [desc, setDesc] = useState(true);
  if (!t.tools.length) return <Empty icon={<Wrench />} title="此时间范围内没有工具调用" />;
  const rows = [...t.tools].sort((a: ToolMetrics, b: ToolMetrics) => {
    const x = a[key];
    const y = b[key];
    const c = typeof x === "string" ? x.localeCompare(y as string) : (x as number) - (y as number);
    return desc ? -c : c;
  });
  const head = (k: Key, label: string, right = true) => (
    <th className={clsx("px-3 py-2.5 font-medium", right ? "text-right" : "pl-5 text-left")} aria-sort={key === k ? (desc ? "descending" : "ascending") : "none"}>
      <button
        type="button"
        className={clsx("inline-flex items-center gap-1 hover:text-ink", key === k && "text-ink")}
        onClick={() => {
          if (key === k) setDesc(!desc);
          else {
            setKey(k);
            setDesc(k !== "name");
          }
        }}
      >
        {label}
        {key === k && (desc ? <ArrowDown className="h-3 w-3" /> : <ArrowUp className="h-3 w-3" />)}
      </button>
    </th>
  );
  return (
    <div className="overflow-x-auto rounded-lg border bg-raised shadow-soft">
      <table className="num w-full min-w-[680px] text-sm">
        <thead>
          <tr className="border-b text-2xs text-ink-3">
            {head("name", "工具", false)}
            <th className="px-3 py-2.5 text-left font-medium">平面</th>
            {COLS.map(([k, l]) => head(k, l))}
          </tr>
        </thead>
        <tbody className="divide-y divide-ink/[0.06]">
          {rows.map((r) => (
            <tr key={r.name} className="row-hover">
              <td className="py-2.5 pl-5 pr-3 font-mono text-xs font-medium text-ink">{r.name}</td>
              <td className="px-3 py-2.5">
                <span className="flex gap-1" title={r.planes.map((p) => PLANE[p]).join("、")}>
                  {r.planes.map((p) => (
                    <PlaneDot key={p} plane={p} />
                  ))}
                </span>
              </td>
              <td className="px-3 py-2.5 text-right text-ink">{r.calls}</td>
              <td className={clsx("px-3 py-2.5 text-right", r.errorPct > 10 ? "text-err" : r.errorPct > 0 ? "text-warn" : "text-ink-3")}>{r.errorPct.toFixed(r.errorPct ? 1 : 0)}%</td>
              <td className={clsx("px-3 py-2.5 text-right", r.timeoutPct > 0 ? "text-warn" : "text-ink-3")}>{r.timeoutPct.toFixed(r.timeoutPct ? 1 : 0)}%</td>
              <td className="px-3 py-2.5 text-right text-ink-2">{duration(r.p50Ms)}</td>
              <td className="px-3 py-2.5 text-right text-ink-2">{duration(r.p95Ms)}</td>
              <td className="px-5 py-2.5 text-right text-ink-2">{duration(r.maxMs)}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
