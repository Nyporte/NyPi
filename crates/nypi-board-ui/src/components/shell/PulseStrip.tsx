// The Plane Pulse Strip (spec §4.3): Chat, Principal, Workers, Needs You, and Today, each a quiet
// capsule that leads to where it is shown in full; the live dot and the drawer's switch at the end.
import clsx from "clsx";
import { PanelRight } from "lucide-react";
import type { ReactNode } from "react";
import { useLocation, useNavigate } from "react-router-dom";
import { useBoard } from "@/store";
import { ConnState } from "./ConnState";
import { usePulse } from "./pulse";

function Capsule({ dot, label, children, onClick, title, disabled }: { dot?: ReactNode; label: string; children: ReactNode; onClick?: () => void; title?: string; disabled?: boolean }) {
  return (
    <button
      type="button"
      onClick={onClick}
      title={title}
      disabled={disabled}
      className="group flex h-8 shrink-0 items-center gap-2 rounded-md px-2.5 text-xs transition-colors enabled:hover:bg-ink/[0.045] disabled:cursor-default"
    >
      {dot}
      <span className="text-ink-3">{label}</span>
      <span className="num flex items-center gap-1.5 font-medium text-ink">{children}</span>
    </button>
  );
}

/** The breathing ring takes the dot's colour as text colour: written out, so Tailwind keeps them. */
const RING: Record<string, string> = { "bg-chat": "text-chat", "bg-principal": "text-principal", "bg-worker": "text-worker" };

function Dot({ tone, busy }: { tone: string; busy?: boolean }) {
  return <span className={clsx("dot", tone, busy && "breathe", busy && RING[tone])} />;
}

const Sep = () => <span className="mx-0.5 h-4 w-px shrink-0 bg-ink/[0.08]" aria-hidden />;

export function PulseStrip() {
  const pulse = usePulse();
  const navigate = useNavigate();
  const send = useBoard((s) => s.drawerSend);
  const open = useBoard((s) => s.drawer.open);
  const onLive = useLocation().pathname === "/";
  return (
    <div className="flex h-[52px] shrink-0 items-center gap-1 border-b px-3">
      <div className="no-scrollbar flex min-w-0 flex-1 items-center gap-0.5 overflow-x-auto">
        <Capsule dot={<Dot tone="bg-chat" busy={pulse.chat.busy} />} label="Chat" onClick={() => navigate("/")} title="Chat：与你对话">
          {pulse.chat.on ? pulse.chat.step : "关闭"}
          {pulse.chat.model && <span className="hidden font-normal text-ink-3 xl:inline">{pulse.chat.model}</span>}
        </Capsule>
        <Capsule
          dot={<Dot tone="bg-principal" busy={pulse.principal.busy} />}
          label="Principal"
          onClick={() => {
            // The Principal's card heads the Active Pool, above the Workers', in the same shape.
            navigate("/work");
            window.setTimeout(() => document.getElementById("principal")?.scrollIntoView({ behavior: "smooth", block: "start" }), 60);
          }}
          title="Principal：负责决策"
        >
          {pulse.principal.on ? pulse.principal.step : "关闭"}
          {pulse.principal.priority && <span className="tag">{pulse.principal.priority}</span>}
          {pulse.principal.suspended > 0 && <span className="tag" title="已挂起">S{pulse.principal.suspended}</span>}
          {pulse.principal.queued > 0 && <span className="tag" title="排队中">Q{pulse.principal.queued}</span>}
        </Capsule>
        <Capsule dot={<Dot tone="bg-worker" busy={pulse.workers.active > 0} />} label="Worker" onClick={() => navigate("/work")} title="Worker：任务池">
          {pulse.workers.active}
          {pulse.workers.retrying > 0 && <span className="tag tag-warn">重试 {pulse.workers.retrying}</span>}
        </Capsule>
        <Sep />
        <Capsule
          dot={<span className="dot" style={{ background: pulse.needs ? "rgb(var(--spark-fill))" : "rgb(var(--ink) / 0.18)" }} />}
          label="待你处理"
          disabled={!pulse.needs}
          title={pulse.needs ? "有事等你处理" : "没有待你处理的事"}
          onClick={() => {
            navigate("/");
            window.setTimeout(() => document.getElementById("needs-you")?.scrollIntoView({ behavior: "smooth", block: "start" }), 60);
          }}
        >
          <span className={pulse.needs ? "text-spark" : undefined}>{pulse.needs}</span>
        </Capsule>
        <Sep />
        <Capsule label="今日" onClick={() => navigate("/health")} title="今日花费、Cache Hit 与错误">
          {pulse.today.cost}
          <span className="text-ink-3">·</span>
          <span className={pulse.today.lowCache ? "text-warn" : undefined}>{pulse.today.cache}</span>
          <span className="hidden font-normal text-ink-3 lg:inline">缓存</span>
          <span className="text-ink-3">·</span>
          <span className={pulse.today.errors ? "text-err" : undefined}>{pulse.today.errors}</span>
          <span className="hidden font-normal text-ink-3 lg:inline">错误</span>
        </Capsule>
      </div>
      <div className="flex shrink-0 items-center gap-2 pl-2">
        <ConnState />
        <button
          type="button"
          onClick={() => {
            if (!onLive) {
              navigate("/");
              send({ type: "showFlight" });
            } else send({ type: "toggle" });
          }}
          aria-pressed={open && onLive}
          title="实况与检查器 (⌘\)"
          className={clsx("btn btn-quiet btn-icon", open && onLive && "bg-ink/[0.06] text-ink")}
        >
          <PanelRight className="h-[17px] w-[17px] stroke-[1.75]" />
        </button>
      </div>
    </div>
  );
}
