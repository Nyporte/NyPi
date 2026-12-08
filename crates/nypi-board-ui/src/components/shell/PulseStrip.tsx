// The top bar over every wide view (spec §4.3): quiet while nothing happens, a capsule each for the
// Principal while it works or holds work, the Workers while they run, and what waits for the user,
// each leading to where it is shown in full. The connection's state and the drawer's switch sit at
// the end; the switch carries a dot while something runs that the shut drawer would show.
import clsx from "clsx";
import { PanelRight } from "lucide-react";
import type { ReactNode } from "react";
import { useLocation, useNavigate } from "react-router-dom";
import { useBoard } from "@/store";
import { ConnState } from "./ConnState";
import { usePulse } from "./pulse";

function Capsule({ dot, label, children, onClick, title, spark }: { dot: ReactNode; label: string; children?: ReactNode; onClick: () => void; title: string; spark?: boolean }) {
  return (
    <button
      type="button"
      onClick={onClick}
      title={title}
      className={clsx(
        "in-fade flex h-8 shrink-0 items-center gap-2 rounded-md px-2.5 text-xs transition-colors",
        spark ? "bg-spark/[0.07] hover:bg-spark/[0.12]" : "hover:bg-ink/[0.045]",
      )}
    >
      {dot}
      <span className={spark ? "font-medium text-spark" : "text-ink-3"}>{label}</span>
      {children && <span className="num flex items-center gap-1.5 font-medium text-ink">{children}</span>}
    </button>
  );
}

/** The breathing ring takes the dot's colour as text colour: written out, so Tailwind keeps them. */
const RING: Record<string, string> = { "bg-principal": "text-principal", "bg-worker": "text-worker" };

function Dot({ tone, busy }: { tone: string; busy?: boolean }) {
  return <span className={clsx("dot", tone, busy && "breathe", busy && RING[tone])} />;
}

/** Scrolls to an element of the view once it has drawn (after a route change, a frame or two). */
function scrollSoon(id: string) {
  window.setTimeout(() => document.getElementById(id)?.scrollIntoView({ behavior: "smooth", block: "start" }), 60);
}

export function PulseStrip() {
  const pulse = usePulse();
  const navigate = useNavigate();
  const send = useBoard((s) => s.drawerSend);
  const open = useBoard((s) => s.drawer.open);
  const onLive = useLocation().pathname === "/";
  const shown = open && onLive;
  // On Live a running plane opens in the drawer; the other views show runs in place, on Work.
  const showRun = (anchor?: string) => {
    if (onLive) send({ type: "showFlight" });
    else {
      navigate("/work");
      if (anchor) scrollSoon(anchor);
    }
  };
  const { principal, workers } = pulse;
  return (
    <div className="flex h-[52px] shrink-0 items-center gap-1 border-b px-3">
      <div className="no-scrollbar flex min-w-0 flex-1 items-center gap-0.5 overflow-x-auto">
        {principal.shown && (
          <Capsule
            dot={<Dot tone="bg-principal" busy={principal.busy} />}
            label="Principal"
            onClick={() => showRun("principal")}
            title={onLive ? "Principal：在实况中查看" : "Principal：在工作中查看"}
          >
            {principal.step && <span>{principal.step}</span>}
            {principal.priority && <span className="tag">{principal.priority}</span>}
            {principal.suspended > 0 && <span className="tag" title="已挂起">挂起 {principal.suspended}</span>}
            {principal.queued > 0 && <span className="tag" title="排队中">排队 {principal.queued}</span>}
          </Capsule>
        )}
        {workers.shown && (
          <Capsule
            dot={<Dot tone="bg-worker" busy={workers.active > 0} />}
            label="Worker"
            onClick={() => showRun()}
            title={onLive ? "Worker：在实况中查看" : "Worker：在工作中查看"}
          >
            {workers.active}
            {workers.retrying > 0 && <span className="tag tag-warn">重试 {workers.retrying}</span>}
          </Capsule>
        )}
        {pulse.needs > 0 && (
          <Capsule
            dot={<span className="dot" style={{ background: "rgb(var(--spark-fill))" }} />}
            label="待你处理"
            spark
            title="有事等你处理"
            onClick={() => {
              if (!onLive) navigate("/");
              scrollSoon("needs-you");
            }}
          >
            <span className="text-spark">{pulse.needs}</span>
          </Capsule>
        )}
      </div>
      <div className="flex shrink-0 items-center gap-1.5 pl-2">
        <ConnState />
        <button
          type="button"
          onClick={() => {
            if (!onLive) {
              navigate("/");
              send({ type: "showFlight" });
            } else send({ type: "toggle" });
          }}
          aria-pressed={shown}
          aria-label={pulse.running && !shown ? "实况与检查器（有运行中的工作）" : "实况与检查器"}
          title="实况与检查器 (⌘\)"
          className={clsx("btn btn-quiet btn-icon relative", shown && "bg-ink/[0.06] text-ink")}
        >
          <PanelRight className="h-[17px] w-[17px] stroke-[1.75]" />
          {pulse.running && !shown && (
            <span
              aria-hidden
              className={clsx("dot breathe absolute right-[5px] top-[5px] h-[6px] w-[6px] ring-2 ring-surface", principal.busy ? "bg-principal text-principal" : "bg-worker text-worker")}
            />
          )}
        </button>
      </div>
    </div>
  );
}
