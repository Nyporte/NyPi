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
  // Before the stream's first word there is nothing to draw yet.
  if (!principal && runs.length === 0) {
    return (
      <Empty icon={<Wind />} title="暂无运行">
        Principal 或 Worker 开始运行后，实况会显示在这里：每一步、Context 占用，以及所运行命令的输出。
      </Empty>
    );
  }
  return (
    <div className="space-y-3 p-4">
      {principal && (
        <>
          <SectionTitle className="!mb-0 px-1">Principal</SectionTitle>
          <PrincipalCard principal={principal} live={principalLive} />
        </>
      )}
      <SectionTitle className="!mb-0 px-1 pt-3" aside={runs.length || undefined}>
        Worker
      </SectionTitle>
      {runs.length === 0 ? (
        <p className="flex items-center gap-2 px-1 text-sm text-ink-3">
          <Layers className="h-4 w-4" />
          当前没有运行中的 Worker
        </p>
      ) : (
        runs.map((r) => <RunCard key={r.process.id} process={r.process} flight={r.flight} />)
      )}
    </div>
  );
}
