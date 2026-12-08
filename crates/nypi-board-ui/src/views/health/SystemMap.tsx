// The System Map (decision D65): every module in its region, connections drawn as curves, each
// module's state read live. Pointing at a module (or moving to it with Tab) lights its connections;
// choosing one (click, Enter, or Space) explains it beside the map, and Escape inside the map lets
// go. On a phone the same modules are a list by region.
import clsx from "clsx";
import { ArrowUpRight, X } from "lucide-react";
import { useMemo, useState } from "react";
import { Link } from "react-router-dom";
import type { EdgeKind, NodeState, Topology, TopoNode } from "@/api/types";
import { layoutTopology } from "@/lib/topoLayout";
import { useWide } from "@/lib/media";
import { useApi } from "@/lib/useApi";
import { ErrorNote, SectionTitle, Skeleton } from "@/components/ui";

const STATE_DOT: Record<NodeState, string> = {
  active: "bg-accent",
  ready: "bg-ok",
  absent: "bg-ink/20",
  off: "bg-ink/20",
  down: "bg-err",
};
// Tailwind sees only whole class names in the source, so the SVG fills are spelled out too.
const STATE_FILL: Record<NodeState, string> = {
  active: "fill-accent",
  ready: "fill-ok",
  absent: "fill-ink/20",
  off: "fill-ink/20",
  down: "fill-err",
};
const STATE_WORD: Record<NodeState, string> = { active: "工作中", ready: "就绪", absent: "未运行", off: "已关闭", down: "故障" };

const EDGE: Record<EdgeKind, string> = {
  message: "rgb(var(--chat))",
  work: "rgb(var(--worker))",
  watch: "rgb(var(--ink-3))",
  record: "rgb(var(--harness))",
  notice: "rgb(var(--spark))",
};

const EDGE_WORD: Record<EdgeKind, string> = { message: "消息", work: "工作", watch: "观察", record: "记录", notice: "通知" };

function Detail({ node, onClose }: { node: TopoNode; onClose: () => void }) {
  return (
    <aside className="rounded-lg border bg-raised p-5 shadow-soft" aria-label={`关于 ${node.name}`}>
      <div className="flex items-start gap-2">
        <span className={clsx("dot mt-[7px]", STATE_DOT[node.state])} />
        <div className="min-w-0 flex-1">
          <p className="text-md font-medium text-ink">{node.name}</p>
          <p className="text-xs text-ink-3">
            {STATE_WORD[node.state]} · {node.status}
          </p>
        </div>
        <button type="button" className="btn btn-quiet btn-icon btn-sm" onClick={onClose} aria-label="关闭">
          <X className="h-3.5 w-3.5" />
        </button>
      </div>
      <p className="mt-3 text-sm leading-relaxed text-ink-2">{node.role}</p>
      {node.facts.length > 0 && (
        <dl className="mt-4 space-y-1.5 border-t pt-3">
          {node.facts.map((f) => (
            <div key={f.label} className="flex gap-3 text-xs">
              <dt className="w-28 shrink-0 text-ink-3">{f.label}</dt>
              <dd className="num min-w-0 break-words text-ink">{f.value}</dd>
            </div>
          ))}
        </dl>
      )}
      <p className="mt-4 truncate font-mono text-2xs text-ink-3">{node.source}</p>
      {node.link && (
        <Link to={node.link} className="mt-3 inline-flex items-center gap-0.5 text-xs font-medium text-accent">
          查看更多
          <ArrowUpRight className="h-3 w-3" />
        </Link>
      )}
    </aside>
  );
}

export function SystemMap() {
  const { data, error, reload } = useApi<Topology>("/api/topology", 5000);
  const wide = useWide();
  const [hover, setHover] = useState<string | null>(null);
  const [chosen, setChosen] = useState<string | null>(null);
  const layout = useMemo(() => (data ? layoutTopology(data) : null), [data]);
  if (!data || !layout) return error ? <ErrorNote error={error} onRetry={reload} /> : <Skeleton lines={10} />;
  const stale = error ? (
    <div className="mb-3">
      <ErrorNote stale error={error} onRetry={reload} />
    </div>
  ) : null;
  const choose = (id: string) => setChosen(chosen === id ? null : id);
  const focus = hover ?? chosen;
  const node = data.nodes.find((n) => n.id === chosen) ?? null;
  const lit = (from: string, to: string) => !focus || from === focus || to === focus;

  if (!wide) {
    return (
      <div className="space-y-8">
        {stale}
        {data.groups.map((g) => (
          <section key={g.id}>
            <SectionTitle className="mb-0.5">{g.title}</SectionTitle>
            <p className="mb-3 text-xs text-ink-3">{g.note}</p>
            <ul className="divide-y divide-ink/[0.06] rounded-lg border bg-raised shadow-soft">
              {data.nodes
                .filter((n) => n.group === g.id)
                .map((n) => (
                  <li key={n.id}>
                    <button type="button" className="flex w-full items-start gap-2.5 px-4 py-3 text-left" aria-expanded={chosen === n.id} onClick={() => choose(n.id)}>
                      <span className={clsx("dot mt-[6px]", STATE_DOT[n.state])} />
                      <span className="min-w-0 flex-1">
                        <span className="block text-sm font-medium text-ink">{n.name}</span>
                        <span className="block truncate text-xs text-ink-3">{n.status}</span>
                      </span>
                    </button>
                    {chosen === n.id && (
                      <div className="px-3 pb-3">
                        <Detail node={n} onClose={() => setChosen(null)} />
                      </div>
                    )}
                  </li>
                ))}
            </ul>
          </section>
        ))}
      </div>
    );
  }

  const pad = 24;
  return (
    <div
      onKeyDown={(e) => {
        if (e.key === "Escape" && chosen) {
          // The map's own Escape: the app's (closing the inspector) does not also run.
          e.preventDefault();
          e.stopPropagation();
          setChosen(null);
        }
      }}
    >
      {stale}
      <div className="mb-4 flex flex-wrap gap-x-5 gap-y-1.5 text-2xs text-ink-3">
        {(Object.keys(EDGE) as EdgeKind[]).map((k) => (
          <span key={k} className="inline-flex items-center gap-1.5">
            <span className="h-[2px] w-4 rounded-full" style={{ background: EDGE[k] }} />
            {EDGE_WORD[k]}
          </span>
        ))}
        <span className="flex-1" />
        {(Object.keys(STATE_WORD) as NodeState[]).filter((s) => s !== "off").map((s) => (
          <span key={s} className="inline-flex items-center gap-1.5">
            <span className={clsx("dot h-[6px] w-[6px]", STATE_DOT[s])} />
            {STATE_WORD[s]}
          </span>
        ))}
      </div>
      <div className={clsx("grid items-start gap-4", node && "2xl:grid-cols-[minmax(0,1fr)_320px]")}>
        <div className="overflow-x-auto rounded-lg border bg-raised shadow-soft">
          <svg
            viewBox={`${-pad} ${-pad} ${layout.width + pad * 2 + 40} ${layout.height + pad * 2}`}
            className="w-full"
            style={{ minWidth: Math.round((layout.width + pad * 2 + 40) * 0.9), maxWidth: layout.width + pad * 2 + 40 }}
            role="img"
            aria-label="系统图"
          >
            {layout.columns.map((c) => {
              const g = data.groups.find((x) => x.id === c.id)!;
              return (
                <g key={c.id}>
                  <text x={c.x} y={18} className="fill-ink text-sm font-semibold">
                    {g.title}
                  </text>
                  <text x={c.x} y={34} className="fill-ink-3 text-2xs">
                    {g.note.length > 34 ? `${g.note.slice(0, 33)}…` : g.note}
                  </text>
                </g>
              );
            })}
            <g fill="none">
              {layout.curves.map((c) => {
                const e = data.edges[c.index];
                const on = lit(c.from, c.to);
                return (
                  <path
                    key={c.index}
                    d={c.d}
                    stroke={EDGE[e?.kind ?? "work"]}
                    strokeWidth={on && focus ? 1.75 : 1.1}
                    strokeOpacity={on ? (focus ? 0.9 : 0.32) : 0.06}
                    strokeDasharray={e?.active ? "4 5" : undefined}
                    className={clsx("transition-[stroke-opacity] duration-200", e?.active && "map-flow")}
                  >
                    <title>{e?.label}</title>
                  </path>
                );
              })}
            </g>
            {data.nodes.map((n) => {
              const b = layout.boxes.get(n.id);
              if (!b) return null;
              const dim = focus && focus !== n.id && !data.edges.some((e) => (e.from === focus && e.to === n.id) || (e.to === focus && e.from === n.id));
              return (
                <g
                  key={n.id}
                  transform={`translate(${b.x} ${b.y})`}
                  className="group cursor-pointer outline-none transition-opacity duration-200"
                  opacity={dim ? 0.35 : 1}
                  role="button"
                  tabIndex={0}
                  aria-label={`${n.name}：${STATE_WORD[n.state]}，${n.status}`}
                  aria-pressed={chosen === n.id}
                  onMouseEnter={() => setHover(n.id)}
                  onMouseLeave={() => setHover(null)}
                  onFocus={() => setHover(n.id)}
                  onBlur={() => setHover(null)}
                  onClick={() => choose(n.id)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" || e.key === " ") {
                      e.preventDefault();
                      choose(n.id);
                    }
                  }}
                >
                  <rect
                    width={b.w}
                    height={b.h}
                    rx={10}
                    className={clsx(chosen === n.id ? "fill-accent/[0.08] stroke-accent/60" : "fill-surface stroke-ink/[0.12] group-focus-visible:stroke-accent/60")}
                    strokeWidth={1}
                  />
                  <circle cx={14} cy={b.h / 2} r={3.5} className={clsx(n.state === "active" && "breathe", STATE_FILL[n.state])} />
                  <text x={26} y={18} className="fill-ink text-xs font-medium">
                    {n.name.length > 22 ? `${n.name.slice(0, 21)}…` : n.name}
                  </text>
                  <text x={26} y={32} className="fill-ink-3 text-2xs">
                    {n.status.length > 26 ? `${n.status.slice(0, 25)}…` : n.status}
                  </text>
                </g>
              );
            })}
          </svg>
        </div>
        {node && (
          <div className="2xl:sticky 2xl:top-4">
            <Detail node={node} onClose={() => setChosen(null)} />
          </div>
        )}
      </div>
    </div>
  );
}
