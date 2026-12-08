// The wide screen's navigation: the mark, the five views, and Settings (whether the page is live is
// in the Plane Pulse Strip).
// In NyPi.app its top strip is left to the traffic lights and the window's drag area.
import clsx from "clsx";
import { Activity, Brain, Layers, MessageCircle, Settings, Waypoints } from "lucide-react";
import type { ReactNode } from "react";
import { NavLink, useLocation } from "react-router-dom";
import { useBoard } from "@/store";
import { inApp } from "@/lib/media";
import { ConnState } from "./ConnState";

function Item({ to, icon, label, badge, pulse, match }: { to: string; icon: ReactNode; label: string; badge?: number; pulse?: boolean; match?: string[] }) {
  const location = useLocation();
  const extra = match?.some((m) => location.pathname.startsWith(m)) ?? false;
  return (
    <NavLink
      to={to}
      end={to === "/"}
      className={({ isActive }) =>
        clsx(
          "group flex h-[34px] items-center gap-2.5 rounded-md px-2.5 text-sm font-medium transition-colors duration-200",
          isActive || extra ? "bg-raised text-ink shadow-soft" : "text-ink-2 hover:bg-ink/[0.04] hover:text-ink",
        )
      }
    >
      <span className="text-ink-3 transition-colors group-hover:text-ink-2 group-aria-[current=page]:text-ink [&>svg]:h-[17px] [&>svg]:w-[17px] [&>svg]:stroke-[1.75]">{icon}</span>
      <span className="flex-1">{label}</span>
      {pulse && <span className="dot breathe bg-worker text-worker" aria-label="运行中" />}
      {badge ? (
        <span className="num grid h-[18px] min-w-[18px] place-items-center rounded-full px-1.5 text-2xs font-semibold on-fill" style={{ background: "rgb(var(--spark-fill))" }}>
          {badge}
        </span>
      ) : null}
    </NavLink>
  );
}

export function Sidebar() {
  const needs = useBoard((s) => s.now?.inbox.length ?? 0);
  const running = useBoard((s) => !!s.now?.processes.some((p) => p.task && p.step.kind !== "idle"));
  return (
    <aside className="flex w-[218px] shrink-0 flex-col px-3 pb-3" style={{ paddingTop: inApp ? "var(--titlebar-h)" : undefined }}>
      <div className={clsx("flex items-center gap-2.5 px-2", inApp ? "h-10" : "h-[60px]")}>
        <img src="/assets/icon.svg" alt="" className="h-[22px] w-[22px] rounded-sm shadow-soft" />
        <span className="display text-xl leading-none text-ink">NyPi</span>
        <span className="flex-1" />
        <ConnState compact />
      </div>
      <nav className="mt-3 flex flex-col gap-0.5" aria-label="视图">
        <Item to="/" icon={<MessageCircle />} label="实时" badge={needs} />
        <Item to="/traces" icon={<Waypoints />} label="Trace" match={["/trace/", "/activation/"]} />
        <Item to="/work" icon={<Layers />} label="工作" pulse={running} match={["/task/"]} />
        <Item to="/brain" icon={<Brain />} label="大脑" />
        <Item to="/health" icon={<Activity />} label="健康" />
      </nav>
      <div className="flex-1" />
      <nav className="flex flex-col gap-0.5" aria-label="设置">
        <Item to="/settings" icon={<Settings />} label="设置" />
      </nav>
    </aside>
  );
}
