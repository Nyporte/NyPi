// The frame around every view: the sidebar (wide) or the top and bottom bars (phone), the content
// sheet with the Plane Pulse Strip on top, the drawer beside it, the toasts, and the locked notice.
// Both layouts are one tree with the view in the same place, so a window resized across the phone
// width keeps the view, its scroll, and what was being typed.
import { useEffect } from "react";
import { Outlet, useLocation } from "react-router-dom";
import { useBoard } from "@/store";
import { inApp, useMedia, useWide } from "@/lib/media";
import { Drawer } from "../drawer/Drawer";
import { Locked } from "./Locked";
import { BottomTabs, MobileTopBar } from "./MobileBars";
import { PulseStrip } from "./PulseStrip";
import { Sidebar } from "./Sidebar";
import { Toasts } from "./Toasts";

export function Shell() {
  const wide = useWide();
  // The drawer opens by itself only where it leaves the conversation room to read: beside a
  // sidebar and a 432px drawer, below this width the chat would be a narrow strip.
  const roomy = useMedia("(min-width: 1280px)");
  const locked = useBoard((s) => s.locked);
  const location = useLocation();
  // The drawer belongs to Live; the other views show runs and spans in place.
  const live = location.pathname === "/";
  const setAuto = useBoard((s) => s.setAutoDrawer);
  useEffect(() => setAuto(roomy), [roomy, setAuto]);
  // On a phone the drawer is a sheet over the page: a new address puts it away.
  useEffect(() => {
    if (!wide && useBoard.getState().drawer.open) useBoard.getState().drawerSend({ type: "close" });
  }, [location.pathname, location.search, wide]);
  if (locked) return <Locked />;
  return (
    <div className={wide ? "flex h-dvh bg-canvas" : "flex h-dvh flex-col bg-canvas"}>
      {wide ? <Sidebar /> : <MobileTopBar />}
      <div
        className={wide ? "flex min-w-0 flex-1 flex-col py-2 pr-2" : "flex min-h-0 flex-1 flex-col"}
        style={wide && inApp ? { paddingTop: "var(--titlebar-h)" } : undefined}
      >
        <main className={wide ? "sheet flex min-h-0 flex-1 flex-col overflow-hidden rounded-lg" : "flex min-h-0 flex-1 flex-col bg-surface"}>
          {wide && <PulseStrip />}
          <div className="flex min-h-0 flex-1">
            <div className="flex min-w-0 flex-1 flex-col">
              <Outlet />
            </div>
            {wide && live && <Drawer />}
          </div>
        </main>
      </div>
      {!wide && <BottomTabs />}
      {!wide && live && <Drawer sheet />}
      <Toasts />
    </div>
  );
}
