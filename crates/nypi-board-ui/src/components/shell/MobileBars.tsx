// The phone's bars (below 900px): a compact top bar with the running planes' dots (none while all is
// idle) and Settings in its right 56px (clear of NyPi.app's drag strip), and the tabs at the bottom.
// The Live tab carries the count of what waits on the user; while it does, a tap on it leads to the
// next thing that waits (decision D146), as the wide bar's capsule does.
import clsx from "clsx";
import { Activity, Brain, Layers, MessageCircle, Settings, Waypoints } from "lucide-react";
import { NavLink, useLocation, useNavigate } from "react-router-dom";
import { inApp } from "@/lib/media";
import { useBoard } from "@/store";
import { ConnState } from "./ConnState";
import { useNeeds, usePulse } from "./pulse";

const TITLES: [string, string][] = [
  ["/traces", "Trace"],
  ["/trace/", "Trace"],
  ["/work", "工作"],
  ["/task/", "任务"],
  ["/activation/", "激活"],
  ["/brain", "大脑"],
  ["/health", "健康"],
  ["/settings", "设置"],
];

export function MobileTopBar() {
  const location = useLocation();
  const pulse = usePulse();
  const send = useBoard((s) => s.drawerSend);
  const navigate = useNavigate();
  const title = TITLES.find(([p]) => location.pathname.startsWith(p))?.[1] ?? "实时";
  // Only what runs is shown, as on the wide bar: nothing at all while every plane is idle.
  const { principal, workers } = pulse;
  const dots = (principal.shown || workers.shown) && (
    <span className="flex items-center gap-1.5">
      {principal.shown && <span className={clsx("dot bg-principal", principal.busy && "breathe text-principal")} />}
      {workers.shown && <span className={clsx("dot bg-worker", workers.active > 0 && "breathe text-worker")} />}
      {workers.active > 0 && <span className="num text-2xs font-medium text-ink-2">{workers.active}</span>}
    </span>
  );
  return (
    <header
      className="relative flex shrink-0 items-center border-b bg-canvas pr-[56px]"
      style={{ height: inApp ? "var(--titlebar-h)" : 52, paddingLeft: inApp ? 78 : 16 }}
    >
      <div className="flex min-w-0 flex-1 items-center gap-2.5">
        {!inApp && <img src="/assets/icon.svg" alt="" className="h-5 w-5 rounded-sm" />}
        <span className="display truncate text-xl leading-none">{title}</span>
        <ConnState compact />
      </div>
      {/* In NyPi.app the strip swallows clicks here, so the pulse is only shown. */}
      {!dots ? null : inApp ? (
        dots
      ) : (
        <button
          type="button"
          className="flex h-9 items-center rounded-full px-2.5 hover:bg-ink/[0.05]"
          onClick={() => {
            if (location.pathname === "/") return send({ type: "showFlight" });
            // A new address puts the sheet away (Shell): open it once the move has been drawn.
            navigate("/");
            window.setTimeout(() => send({ type: "showFlight" }), 0);
          }}
          aria-label="打开实况"
        >
          {dots}
        </button>
      )}
      <NavLink
        to="/settings"
        aria-label="设置"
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
  const needs = useNeeds();
  const jumpToNeed = useBoard((s) => s.jumpToNeed);
  const location = useLocation();
  const tabs = [
    { to: "/", label: "实时", icon: MessageCircle, also: [] as string[] },
    { to: "/traces", label: "Trace", icon: Waypoints, also: ["/trace/", "/activation/"] },
    { to: "/work", label: "工作", icon: Layers, also: ["/task/"] },
    { to: "/brain", label: "大脑", icon: Brain, also: [] },
    { to: "/health", label: "健康", icon: Activity, also: [] },
  ];
  return (
    <nav className="safe-bottom shrink-0 border-t bg-canvas" aria-label="视图">
      <div className="grid h-[56px] grid-cols-5">
        {tabs.map(({ to, label, icon: Icon, also }) => (
          <NavLink
            key={to}
            to={to}
            end={to === "/"}
            onClick={to === "/" && needs > 0 ? jumpToNeed : undefined}
            className={({ isActive }) =>
              clsx(
                "relative flex flex-col items-center justify-center gap-1 text-2xs font-medium transition-colors",
                isActive || also.some((a) => location.pathname.startsWith(a)) ? "text-ink" : "text-ink-3",
              )
            }
          >
            <Icon className="h-[21px] w-[21px] stroke-[1.6]" />
            {label}
            {to === "/" && needs > 0 && (
              <span className="num absolute left-1/2 top-1.5 ml-2 grid h-4 min-w-4 place-items-center rounded-full bg-spark-fill px-1 text-2xs font-semibold on-fill" aria-label={`待你处理 ${needs}`}>
                {needs}
              </span>
            )}
          </NavLink>
        ))}
      </div>
    </nav>
  );
}
