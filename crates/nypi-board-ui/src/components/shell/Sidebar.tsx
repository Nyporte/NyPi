// The wide screen's navigation: the mark, the five views, and Settings (whether the page is live is
// in the Plane Pulse Strip).
// In NyPi.app its top strip is left to the traffic lights and the window's drag area.
import clsx from "clsx";
import { Activity, Brain, Layers, MessageCircle, Settings, Waypoints } from "lucide-react";
import type { ReactNode } from "react";
import { NavLink, useLocation } from "react-router-dom";
import { useBoard } from "@/store";
import { inApp } from "@/lib/media";

function Item({ to, icon, label, badge, pulse, match }: { to: string; icon: ReactNode; label: string; badge?: number; pulse?: boolean; match?: string[] }) {
  const location = useLocation();
  const extra = match?.some((m) => location.pathname.startsWith(m)) ?? false;
  return (
    <NavLink
      to={to}
      end={to === "/"}
      className={({ isActive }) =>
        clsx(
          "group flex h-[34px] items-center gap-2.5 rounded-[9px] px-2.5 text-[13.5px] font-medium transition-all duration-200",
          isActive || extra ? "bg-raised text-ink shadow-soft" : "text-ink-2 hover:bg-ink/[0.04] hover:text-ink",
        )
      }
    >
      <span className="text-ink-3 transition-colors group-hover:text-ink-2 group-aria-[current=page]:text-ink [&>svg]:h-[17px] [&>svg]:w-[17px] [&>svg]:stroke-[1.75]">{icon}</span>
      <span className="flex-1">{label}</span>
      {pulse && <span className="dot breathe bg-worker text-worker" aria-label="Running" />}
      {badge ? (
        <span className="num grid h-[18px] min-w-[18px] place-items-center rounded-full px-1.5 text-2xs font-semibold text-white" style={{ background: "rgb(var(--spark-fill))" }}>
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
        <img src="/assets/icon.svg" alt="" className="h-[22px] w-[22px] rounded-[6px] shadow-soft" />
        <span className="display text-[20px] leading-none text-ink">NyPi</span>
      </div>
      <nav className="mt-3 flex flex-col gap-0.5" aria-label="Views">
        <Item to="/" icon={<MessageCircle />} label="Live" badge={needs} />
        <Item to="/traces" icon={<Waypoints />} label="Traces" match={["/trace/", "/activation/"]} />
        <Item to="/work" icon={<Layers />} label="Work" pulse={running} match={["/task/"]} />
        <Item to="/brain" icon={<Brain />} label="Brain" />
        <Item to="/health" icon={<Activity />} label="Health" />
      </nav>
      <div className="flex-1" />
      <nav className="flex flex-col gap-0.5" aria-label="Settings">
        <Item to="/settings" icon={<Settings />} label="Settings" />
      </nav>
    </aside>
  );
}
