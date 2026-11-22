// Health (`/health`): Economics & Cache, Tool Health, Reliability, Devices & Nodes, and the System
// Map. One telemetry read serves the first three.
import { useState } from "react";
import type { Telemetry } from "@/api/types";
import { useApi } from "@/lib/useApi";
import { ErrorNote, PageHead, Skeleton, Tabs, useTab, type TabDef } from "@/components/ui";
import { Devices } from "./Devices";
import { Economics } from "./Economics";
import { Reliability } from "./Reliability";
import { SystemMap } from "./SystemMap";
import { ToolHealth } from "./ToolHealth";

const TABS: TabDef[] = [
  { id: "economics", label: "Economics & Cache" },
  { id: "tools", label: "Tool Health" },
  { id: "reliability", label: "Reliability" },
  { id: "devices", label: "Devices & Nodes" },
  { id: "system", label: "System Map" },
];

export function HealthView() {
  const [tab, setTab] = useTab(TABS);
  const [days, setDays] = useState(7);
  const needsTelemetry = tab === "economics" || tab === "tools" || tab === "reliability";
  const { data, error, reload } = useApi<Telemetry>(needsTelemetry ? `/api/telemetry?days=${days}` : null, 60_000);
  const range = needsTelemetry && (
    <div className="segmented">
      {[1, 7, 30].map((d) => (
        <button key={d} type="button" aria-pressed={days === d} onClick={() => setDays(d)}>
          {d === 1 ? "Today" : `${d} days`}
        </button>
      ))}
    </div>
  );
  return (
    <div className="min-h-0 flex-1 overflow-y-auto">
      <PageHead title="Health" lede="What the three planes spend and how reliably they run, the devices they run on, and the whole system as a map." aside={range}>
        <Tabs tabs={TABS} current={tab} onChange={setTab} />
      </PageHead>
      <div className="px-6 pb-16 pt-6 md:px-10">
        {needsTelemetry && <div className="mb-5 md:hidden">{range}</div>}
        {needsTelemetry && (error ? <ErrorNote error={error} onRetry={reload} /> : !data ? <Skeleton lines={8} /> : null)}
        {data && tab === "economics" && <Economics t={data} />}
        {data && tab === "tools" && <ToolHealth t={data} />}
        {data && tab === "reliability" && <Reliability t={data} />}
        {tab === "devices" && <Devices />}
        {tab === "system" && <SystemMap />}
      </div>
    </div>
  );
}
