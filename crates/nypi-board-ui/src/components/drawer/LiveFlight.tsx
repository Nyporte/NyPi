// The drawer's Live Flight: the Principal (what it is deciding, its step, its words as they come,
// what waits behind it, or that it is between activations) and a card for every running Worker, in
// the same shape (components/run).
import { Layers, Wind } from "lucide-react";
import { useBoard } from "@/store";
import { workerRuns } from "@/lib/derive";
import { PrincipalCard } from "../run/PrincipalCard";
import { RunCard } from "../run/RunCard";
import { Empty, SectionTitle } from "../ui";

export function LiveFlight() {
  const now = useBoard((s) => s.now);
  const principalLive = useBoard((s) => s.principalLive);
  const workers = useBoard((s) => s.workers);
  const principal = now?.planes?.principal ?? null;
  const runs = workerRuns(now, workers);
  if (!principal?.on && runs.length === 0) {
    return (
      <Empty icon={<Wind />} title="All quiet">
        When the Principal or a Worker starts, its flight shows here: each step, the Context it fills, and the output of what it runs.
      </Empty>
    );
  }
  return (
    <div className="space-y-3 p-4">
      {principal?.on && (
        <>
          <SectionTitle className="!mb-0 px-1">Principal</SectionTitle>
          <PrincipalCard principal={principal} live={principalLive} />
        </>
      )}
      <SectionTitle className="!mb-0 px-1 pt-3" aside={runs.length || undefined}>
        Workers
      </SectionTitle>
      {runs.length === 0 ? (
        <p className="flex items-center gap-2 px-1 text-sm text-ink-3">
          <Layers className="h-4 w-4" />
          No Worker is running now.
        </p>
      ) : (
        runs.map((r) => <RunCard key={r.process.id} process={r.process} flight={r.flight} />)
      )}
    </div>
  );
}
