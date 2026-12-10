// Brain (`/brain`): what Lucia keeps, read-only: the Vault, Memory, the Portrait, her Self prompt
// and Reflections, the Global Duty Review's passes, and Assets. The Outbox is Health's, the
// Specialists are Settings'.
import type { BrainSummary } from "@/api/types";
import { useApi } from "@/lib/useApi";
import { useRememberedTab } from "@/lib/routes";
import { PageHead, Tabs, type TabDef } from "@/components/ui";
import { Assets } from "./Assets";
import { Dmn } from "./Dmn";
import { Memory } from "./Memory";
import { Portrait } from "./Portrait";
import { SelfReflections } from "./SelfReflections";
import { Vault } from "./Vault";

export function BrainView() {
  const { data: sum } = useApi<BrainSummary>("/api/brain/summary", 60_000);
  const tabs: TabDef[] = [
    { id: "vault", label: "Vault", count: sum?.vaultNotes },
    { id: "memory", label: "Memory", count: sum?.memories },
    { id: "portrait", label: "Portrait", count: sum?.portraitTraits },
    { id: "self", label: "自省", count: sum?.reflections },
    // The id is the pass log's older name, so an address saved before decision D145 still opens it.
    { id: "dmn", label: "履职复盘", count: sum?.dmnToday },
    { id: "assets", label: "资产", count: sum?.assets },
  ];
  // Each tab keeps its own address (the note open in the Vault) for when it is opened again.
  const [tab, setTab] = useRememberedTab("brain", tabs.map((t) => t.id));
  const vault = tab === "vault";
  return (
    <div className={vault ? "flex min-h-0 flex-1 flex-col" : "min-h-0 flex-1 overflow-y-auto"}>
      <PageHead title="大脑" lede={`${sum?.agent || "Lucia"} 对世界、对你的了解与认知。`}>
        {/* On a phone the bar scrolls sideways, as Health's does. */}
        <Tabs tabs={tabs} current={tab} onChange={setTab} />
      </PageHead>
      {vault ? (
        <Vault />
      ) : (
        <div className="px-6 pb-16 pt-6 md:px-10">
          {tab === "memory" && <Memory />}
          {tab === "portrait" && <Portrait />}
          {tab === "self" && <SelfReflections />}
          {tab === "dmn" && <Dmn summary={sum} />}
          {tab === "assets" && <Assets />}
        </div>
      )}
    </div>
  );
}
