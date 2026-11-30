// Work (`/work`): the Active Pool with full control, Goals & Campaigns with each goal's plan.md
// beside it, and every Schedule.
import { useBoard } from "@/store";
import { useRememberedTab } from "@/lib/routes";
import { PageHead, Tabs, type TabDef } from "@/components/ui";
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
  // Each tab keeps its own address (the chosen goal) for when it is opened again.
  const [tab, setTab] = useRememberedTab("work", tabs.map((t) => t.id));
  return (
    <div className="min-h-0 flex-1 overflow-y-auto">
      <PageHead title="Work" lede="What the Principal and the Workers are doing, the goals they serve, and what is set to run.">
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
