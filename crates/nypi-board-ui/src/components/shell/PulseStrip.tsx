// Floating top-right controls over wide views (spec §4.3): no permanent empty bar while idle.
// Active capsules (Principal working/holding, running Workers, Needs You) appear in a frosted pill
// only when present, beside the Live view's drawer toggle (when the drawer is shut). Connection
// state sits quietly in the sidebar beside the NyPi mark. The Needs You capsule leads to the
// conversation, to the next thing that waits there, and round all of them when pressed again
// (decision D146).
import clsx from "clsx";
import { PanelRight } from "lucide-react";
import type { ReactNode } from "react";
import { useLocation, useNavigate } from "react-router-dom";
import { useBoard } from "@/store";
import { usePulse } from "./pulse";

function Capsule({ dot, label, children, onClick, title, spark }: { dot: ReactNode; label: string; children?: ReactNode; onClick: () => void; title: string; spark?: boolean }) {
  return (
    <button
      type="button"
      onClick={onClick}
      title={title}
      className={clsx(
        "in-fade flex h-7 shrink-0 items-center gap-1.5 rounded-full px-2.5 text-xs transition-colors",
        spark ? "bg-spark/[0.10] hover:bg-spark/[0.16]" : "hover:bg-ink/[0.06]",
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
  const jumpToNeed = useBoard((s) => s.jumpToNeed);
  const open = useBoard((s) => s.drawer.open);
  const onLive = useLocation().pathname === "/";
  const shown = open && onLive;
  const { principal, workers } = pulse;
  const hasCapsules = principal.shown || workers.shown || pulse.needs > 0;
  const showToggle = onLive && !shown;
  if (!hasCapsules && !showToggle) return null;

  // On Live a running plane opens in the drawer; the other views show runs in place, on Work.
  const showRun = (anchor?: string) => {
    if (onLive) send({ type: "showFlight" });
    else {
      navigate("/work");
      if (anchor) scrollSoon(anchor);
    }
  };

  return (
    <div className="pointer-events-none absolute inset-x-0 top-3 z-20 flex items-center justify-end gap-1.5 px-3">
      {hasCapsules && (
        <div className="no-scrollbar pointer-events-auto flex max-w-[calc(100%-3rem)] items-center gap-0.5 overflow-x-auto rounded-full border bg-surface/85 px-1 py-0.5 shadow-soft backdrop-blur-md">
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
              dot={<span className="dot bg-spark-fill" />}
              label="待你处理"
              spark
              title={pulse.needs > 1 ? "有事等你处理：再按一次看下一项" : "有事等你处理：在对话中查看"}
              onClick={() => {
                if (!onLive) navigate("/");
                jumpToNeed();
              }}
            >
              <span className="text-spark">{pulse.needs}</span>
            </Capsule>
          )}
        </div>
      )}
      {showToggle && (
        <button
          type="button"
          onClick={() => send({ type: "toggle" })}
          aria-pressed={false}
          aria-label={pulse.running ? "实况与检查器（有运行中的工作）" : "实况与检查器"}
          title="实况与检查器 (⌘\)"
          className="btn btn-quiet btn-icon pointer-events-auto relative bg-surface/80 backdrop-blur-md hover:bg-raised"
        >
          <PanelRight className="h-[17px] w-[17px] stroke-[1.75]" />
          {pulse.running && (
            <span
              aria-hidden
              className={clsx("dot breathe absolute right-[5px] top-[5px] h-[6px] w-[6px] ring-2 ring-surface", principal.busy ? "bg-principal text-principal" : "bg-worker text-worker")}
            />
          )}
        </button>
      )}
    </div>
  );
}
