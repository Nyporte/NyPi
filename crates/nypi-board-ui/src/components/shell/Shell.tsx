// The frame around every view: the sidebar (wide) or the top and bottom bars (phone), the content
// sheet with the Plane Pulse Strip on top, the drawer beside it, the toasts, and the locked notice.
import { useEffect } from "react";
import { Outlet, useLocation } from "react-router-dom";
import { useBoard } from "@/store";
import { inApp, useWide } from "@/lib/media";
import { Drawer } from "../drawer/Drawer";
import { Locked } from "./Locked";
import { BottomTabs, MobileTopBar } from "./MobileBars";
import { PulseStrip } from "./PulseStrip";
import { Sidebar } from "./Sidebar";
import { Toasts } from "./Toasts";

export function Shell() {
  const wide = useWide();
  const locked = useBoard((s) => s.locked);
  // The drawer belongs to Live; the other views show runs and spans in place.
  const live = useLocation().pathname === "/";
  const setAuto = useBoard((s) => s.setAutoDrawer);
  useEffect(() => setAuto(wide), [wide, setAuto]);
  if (locked) return <Locked />;
  if (!wide) {
    return (
      <div className="flex h-dvh flex-col bg-canvas">
        <MobileTopBar />
        <main className="flex min-h-0 flex-1 flex-col bg-surface">
          <Outlet />
        </main>
        <BottomTabs />
        {live && <Drawer sheet />}
        <Toasts />
      </div>
    );
  }
  return (
    <div className="flex h-dvh bg-canvas">
      <Sidebar />
      <div className="flex min-w-0 flex-1 flex-col py-2 pr-2" style={inApp ? { paddingTop: "var(--titlebar-h)" } : undefined}>
        <main className="sheet flex min-h-0 flex-1 flex-col overflow-hidden rounded-[14px]">
          <PulseStrip />
          <div className="flex min-h-0 flex-1">
            <div className="flex min-w-0 flex-1 flex-col">
              <Outlet />
            </div>
            {live && <Drawer />}
          </div>
        </main>
      </div>
      <Toasts />
    </div>
  );
}
