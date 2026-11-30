// Devices & Nodes: each device linked to the hub (here or away, its NyPi version, how it is paired,
// its tools), join requests on top with their answers, and the NyPi processes connected now.
import clsx from "clsx";
import { Laptop, MonitorSmartphone, Server, Smartphone } from "lucide-react";
import { useBoard } from "@/store";
import { ago, shortModel } from "@/lib/format";
import { NeedsYou } from "@/components/needs/NeedsYou";
import { Empty, SectionTitle, Skeleton } from "@/components/ui";
import { stepWords } from "@/lib/derive";

function DeviceIcon({ kind, system }: { kind: string; system: string }) {
  const c = "h-[18px] w-[18px] stroke-[1.75]";
  if (kind === "android" || kind === "iphone") return <Smartphone className={c} />;
  if (/linux/i.test(system)) return <Server className={c} />;
  if (kind === "computer") return <Laptop className={c} />;
  return <MonitorSmartphone className={c} />;
}

export function Devices() {
  const devices = useBoard((s) => s.now?.devices);
  const inbox = useBoard((s) => s.now?.inbox);
  const processes = useBoard((s) => s.now?.processes);
  const joins = (inbox ?? []).filter((i) => i.kind === "join");
  // Before the live stream's first word, nothing is known: not "only this computer".
  const known = useBoard((s) => s.now !== null);
  if (!known) return <Skeleton lines={8} />;
  return (
    <div className="space-y-10">
      {joins.length > 0 && (
        <div className="max-w-[720px]">
          <NeedsYou items={joins} />
        </div>
      )}
      <section>
        <SectionTitle aside={devices?.length ?? 0}>Devices</SectionTitle>
        {!devices?.length ? (
          <Empty icon={<Laptop />} title="Only this computer">
            Link another computer with <span className="font-mono">nypi node</span> on it, or open this board on a phone through the entry, and it shows here.
          </Empty>
        ) : (
          <div className="grid gap-3 md:grid-cols-2 xl:grid-cols-3">
            {devices.map((d) => (
              <article key={d.name} className="rounded-lg border bg-raised p-5 shadow-soft">
                <div className="flex items-start gap-3">
                  <span className="grid h-10 w-10 shrink-0 place-items-center rounded-md bg-sunken text-ink-2">
                    <DeviceIcon kind={d.kind} system={d.system} />
                  </span>
                  <div className="min-w-0 flex-1">
                    <p className="truncate text-md font-medium text-ink">{d.name}</p>
                    <p className="truncate text-xs text-ink-3">{[d.system, d.version && `NyPi ${d.version}`].filter(Boolean).join(" · ") || "A browser"}</p>
                  </div>
                  <span className={clsx("inline-flex items-center gap-1.5 text-2xs font-medium", d.connected ? "text-ok" : "text-ink-3")}>
                    <span className={clsx("dot h-[6px] w-[6px]", d.connected ? "bg-ok" : "bg-ink/25")} />
                    {d.connected ? "Here" : "Away"}
                  </span>
                </div>
                <p className="num mt-3 text-xs text-ink-3">
                  {d.connected ? "Connected" : "Last seen"} {ago(d.since)}
                  {d.running > 0 && <> · {d.running} running</>}
                </p>
                {(d.paired.length > 0 || d.tools.length > 0 || (d.harnesses?.length ?? 0) > 0) && (
                  <div className="mt-3 flex flex-wrap gap-1">
                    {d.paired.map((p) => (
                      <span key={p} className={clsx("tag", p === "personal" ? "tag-accent" : "")}>
                        {p}
                      </span>
                    ))}
                    {d.harnesses?.map((h) => (
                      <span
                        key={`harness-${h.name}`}
                        className={clsx("tag", h.available ? "tag-accent" : "text-ink-3")}
                        title={h.available ? `Coding agent ${h.name}` : `Coding agent ${h.name} (unavailable)`}
                      >
                        {h.name}
                        {!h.available && <span className="sr-only"> (unavailable)</span>}
                      </span>
                    ))}
                    {d.tools.map((t) => (
                      <span key={t} className="tag font-mono">
                        {t}
                      </span>
                    ))}
                  </div>
                )}
              </article>
            ))}
          </div>
        )}
      </section>
      <section>
        <SectionTitle aside={processes?.length ?? 0}>Connected processes</SectionTitle>
        {!processes?.length ? (
          <Empty compact title="No NyPi process is connected" />
        ) : (
          <div className="overflow-x-auto rounded-lg border bg-raised shadow-soft">
            <table className="num w-full min-w-[640px] text-sm">
              <thead>
                <tr className="border-b text-left text-2xs text-ink-3">
                  <th className="px-5 py-2.5 font-medium">Process</th>
                  <th className="px-3 py-2.5 font-medium">Front end</th>
                  <th className="px-3 py-2.5 font-medium">Model</th>
                  <th className="px-3 py-2.5 font-medium">Doing</th>
                  <th className="px-5 py-2.5 text-right font-medium">Connected</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-ink/[0.06]">
                {processes.map((p) => (
                  <tr key={p.id}>
                    <td className="px-5 py-2.5">
                      <span className="font-mono text-xs text-ink">{p.id}</span>
                      <span className="ml-2 text-2xs text-ink-3">pid {p.pid}</span>
                    </td>
                    <td className="px-3 py-2.5 text-ink-2">{p.frontEnd}</td>
                    <td className="px-3 py-2.5 font-mono text-xs text-ink-2">{shortModel(p.model)}</td>
                    <td className="max-w-[280px] truncate px-3 py-2.5 text-ink-2">{p.task ? `${stepWords(p.step)} · ${p.task.goal}` : stepWords(p.step)}</td>
                    <td className="px-5 py-2.5 text-right text-ink-3">{ago(p.connectedAt)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </section>
    </div>
  );
}
