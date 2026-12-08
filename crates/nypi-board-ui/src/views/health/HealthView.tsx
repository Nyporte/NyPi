// Health (`/health`): Economics & Cache, Tool Health, Reliability, the Outbox's deliveries, Devices &
// Nodes, and the System Map. One telemetry read serves the first three.
import clsx from "clsx";
import { useEffect, useState } from "react";
import type { Telemetry } from "@/api/types";
import { useApi } from "@/lib/useApi";
import { ErrorNote, PageHead, Skeleton, Spinner, Tabs, useTab, type TabDef } from "@/components/ui";
import { Devices } from "./Devices";
import { Economics } from "./Economics";
import { Outbox } from "./Outbox";
import { Reliability } from "./Reliability";
import { SystemMap } from "./SystemMap";
import { ToolHealth } from "./ToolHealth";

const TABS: TabDef[] = [
  { id: "economics", label: "开销与缓存" },
  { id: "tools", label: "工具状况" },
  { id: "reliability", label: "可靠性" },
  { id: "outbox", label: "发件箱" },
  { id: "devices", label: "设备与节点" },
  { id: "system", label: "系统图" },
];

export function HealthView() {
  const [tab, setTab] = useTab(TABS);
  const [days, setDays] = useState(7);
  const needsTelemetry = tab === "economics" || tab === "tools" || tab === "reliability";
  // Another range keeps the last numbers in view, dimmed, until its own arrive.
  const { data, error, loading, reload } = useApi<Telemetry>(needsTelemetry ? `/api/telemetry?days=${days}` : null, 60_000, { keep: true });
  const [shownDays, setShownDays] = useState(days);
  useEffect(() => {
    if (data) setShownDays(data.days || days);
  }, [data]); // what arrived answers the range asked when it was read
  const stale = loading && !!data && shownDays !== days;
  const range = needsTelemetry && (
    <div className="flex items-center gap-2">
      {stale && <Spinner className="text-ink-3" />}
      <div className="segmented" role="group" aria-label="时间范围">
        {[1, 7, 30].map((d) => (
          <button key={d} type="button" aria-pressed={days === d} onClick={() => setDays(d)}>
            {d === 1 ? "今天" : `${d} 天`}
          </button>
        ))}
      </div>
    </div>
  );
  return (
    <div className="min-h-0 flex-1 overflow-y-auto">
      <PageHead title="健康" lede="三个平面的开销与可靠性、通知的送达、运行所在的设备，以及整个系统的全貌。" aside={range}>
        <Tabs tabs={TABS} current={tab} onChange={setTab} />
      </PageHead>
      <div className="px-6 pb-16 pt-6 md:px-10">
        {needsTelemetry && <div className="mb-5 md:hidden">{range}</div>}
        {needsTelemetry && !data && (error ? <ErrorNote error={error} onRetry={reload} /> : <Skeleton lines={8} />)}
        {needsTelemetry && data && error && (
          <div className="mb-4">
            <ErrorNote stale error={error} onRetry={reload} />
          </div>
        )}
        {needsTelemetry && data && (
          <div className={clsx("transition-opacity duration-200", stale && "opacity-60")} aria-busy={stale || undefined}>
            {tab === "economics" && <Economics t={data} />}
            {tab === "tools" && <ToolHealth t={data} />}
            {tab === "reliability" && <Reliability t={data} />}
          </div>
        )}
        {tab === "outbox" && <Outbox />}
        {tab === "devices" && <Devices />}
        {tab === "system" && <SystemMap />}
      </div>
    </div>
  );
}
