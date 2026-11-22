// The phone's bars (below 900px): a compact top bar with the planes' pulse and Settings in its
// right 56px (clear of NyPi.app's drag strip), and four tabs at the bottom.
import clsx from "clsx";
import { Activity, Brain, Layers, MessageCircle, Settings, Waypoints } from "lucide-react";
import { NavLink, useLocation, useNavigate } from "react-router-dom";
import { inApp } from "@/lib/media";
import { useBoard } from "@/store";
import { ConnState } from "./ConnState";
import { usePulse } from "./pulse";

const TITLES: [string, string][] = [
  ["/traces", "Traces"],
  ["/trace/", "Trace"],
  ["/work", "Work"],
  ["/task/", "Task"],
  ["/activation/", "Activation"],
  ["/brain", "Brain"],
  ["/health", "Health"],
  ["/settings", "Settings"],
];

export function MobileTopBar() {
  const location = useLocation();
  const pulse = usePulse();
  const send = useBoard((s) => s.drawerSend);
  const navigate = useNavigate();
  const title = TITLES.find(([p]) => location.pathname.startsWith(p))?.[1] ?? "Live";
  const dots = (
    <span className="flex items-center gap-1.5">
      <span className={clsx("dot bg-chat", pulse.chat.busy && "breathe text-chat")} />
      <span className={clsx("dot bg-principal", pulse.principal.busy && "breathe text-principal")} />
      <span className={clsx("dot bg-worker", pulse.workers.active > 0 && "breathe text-worker")} />
      {pulse.workers.active > 0 && <span className="num text-2xs font-medium text-ink-2">{pulse.workers.active}</span>}
    </span>
  );
  return (
    <header
      className="relative flex shrink-0 items-center border-b bg-canvas pr-[56px]"
      style={{ height: inApp ? "var(--titlebar-h)" : 52, paddingLeft: inApp ? 78 : 16 }}
    >
      <div className="flex min-w-0 flex-1 items-center gap-2.5">
        {!inApp && <img src="/assets/icon.svg" alt="" className="h-5 w-5 rounded-[5px]" />}
        <span className="display truncate text-[18px] leading-none">{title}</span>
        <ConnState compact />
      </div>
      {/* In NyPi.app the strip swallows clicks here, so the pulse is only shown. */}
      {inApp ? (
        dots
      ) : (
        <button type="button" className="flex h-9 items-center rounded-full px-2.5 hover:bg-ink/[0.05]" onClick={() => {
            navigate("/");
            send({ type: "showFlight" });
          }} aria-label="Open Live Flight">
          {dots}
        </button>
      )}
      <NavLink
        to="/settings"
        aria-label="Settings"
        className={({ isActive }) =>
          clsx("absolute right-0 top-0 grid h-full w-[56px] place-items-center text-ink-2 transition-colors hover:text-ink", isActive && "text-ink")
        }
      >
        <Settings className="h-[19px] w-[19px] stroke-[1.75]" />
      </NavLink>
    </header>
  );
}

export function BottomTabs() {
  const needs = useBoard((s) => s.now?.inbox.length ?? 0);
  const location = useLocation();
  const tabs = [
    { to: "/", label: "Live", icon: MessageCircle, also: [] as string[] },
    { to: "/traces", label: "Traces", icon: Waypoints, also: ["/trace/", "/activation/"] },
    { to: "/work", label: "Work", icon: Layers, also: ["/task/"] },
    { to: "/brain", label: "Brain", icon: Brain, also: [] },
    { to: "/health", label: "Health", icon: Activity, also: [] },
  ];
  return (
    <nav className="safe-bottom shrink-0 border-t bg-canvas/90 backdrop-blur-xl" aria-label="Views">
      <div className="grid h-[56px] grid-cols-5">
        {tabs.map(({ to, label, icon: Icon, also }) => (
          <NavLink
            key={to}
            to={to}
            end={to === "/"}
            className={({ isActive }) =>
              clsx(
                "relative flex flex-col items-center justify-center gap-1 text-[10.5px] font-medium transition-colors",
                isActive || also.some((a) => location.pathname.startsWith(a)) ? "text-ink" : "text-ink-3",
              )
            }
          >
            <Icon className="h-[21px] w-[21px] stroke-[1.6]" />
            {label}
            {to === "/" && needs > 0 && (
              <span className="num absolute left-1/2 top-1.5 ml-2 grid h-4 min-w-4 place-items-center rounded-full px-1 text-[9.5px] font-semibold text-white" style={{ background: "rgb(var(--spark-fill))" }}>
                {needs}
              </span>
            )}
          </NavLink>
        ))}
      </div>
    </nav>
  );
}
