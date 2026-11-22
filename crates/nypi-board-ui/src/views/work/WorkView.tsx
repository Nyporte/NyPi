// Work (`/work`): the Active Pool with full control, Goals & Campaigns with each goal's plan.md
// beside it, and every Schedule.
import { useBoard } from "@/store";
import { PageHead, Tabs, useTab, type TabDef } from "@/components/ui";
import { ActivePool } from "./ActivePool";
import { Goals } from "./Goals";
import { Schedules } from "./Schedules";

export function WorkView() {
  const active = useBoard((s) => s.now?.processes.filter((p) => p.task).length ?? 0);
  const tabs: TabDef[] = [
    { id: "pool", label: "Active Pool", count: active },
    { id: "goals", label: "Goals & Campaigns" },
    { id: "schedules", label: "Schedules" },
  ];
  const [tab, setTab] = useTab(tabs);
  return (
    <div className="min-h-0 flex-1 overflow-y-auto">
      <PageHead title="Work" lede="What the Workers are doing, the goals it serves, and what is set to run.">
        <Tabs tabs={tabs} current={tab} onChange={setTab} />
      </PageHead>
      <div className="px-6 pb-16 pt-6 md:px-10">
        {tab === "pool" && <ActivePool />}
        {tab === "goals" && <Goals />}
        {tab === "schedules" && <Schedules />}
      </div>
    </div>
  );
}
