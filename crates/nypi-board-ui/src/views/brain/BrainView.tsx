// Brain (`/brain`): what Lucia keeps, read-only: the Vault, Memory, the Portrait, her Self prompt
// and Reflections, the DMN's idle passes, and Assets with the Outbox and Specialists.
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
    { id: "self", label: "Self & Reflections", count: sum?.reflections },
    { id: "dmn", label: "DMN" },
    { id: "assets", label: "Assets & Outbox", count: sum?.assets },
  ];
  // Each tab keeps its own address (the note open in the Vault) for when it is opened again.
  const [tab, setTab] = useRememberedTab("brain", tabs.map((t) => t.id));
  const vault = tab === "vault";
  return (
    <div className={vault ? "flex min-h-0 flex-1 flex-col" : "min-h-0 flex-1 overflow-y-auto"}>
      <PageHead title="Brain" lede={`What ${sum?.agent || "Lucia"} knows and believes, about the world and about you.`}>
        <Tabs tabs={tabs} current={tab} onChange={setTab} className="hidden sm:flex" />
        {/* Six tabs do not fit a phone's width: there they are one picker. */}
        <select className="field touch:text-base sm:hidden" value={tab} onChange={(e) => setTab(e.target.value)} aria-label="Part of the Brain">
          {tabs.map((t) => (
            <option key={t.id} value={t.id}>
              {typeof t.label === "string" ? t.label : t.id}
              {t.count ? ` (${t.count})` : ""}
            </option>
          ))}
        </select>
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
