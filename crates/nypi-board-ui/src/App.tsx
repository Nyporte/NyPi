// The app's root: the one live stream, the routes (with the old addresses sent where they live
// now), the global keys (⌘\ the drawer, Esc the inspector, / and ⌘K the composer), and the shell.
import { lazy, Suspense, useEffect } from "react";
import { Navigate, Route, Routes, useLocation, useNavigate } from "react-router-dom";
import { hello } from "./api/client";
import { openRootStream } from "./api/live";
import { useNeeds } from "./components/shell/pulse";
import { Shell } from "./components/shell/Shell";
import { legacyRedirect } from "./lib/routes";
import { useBoard } from "./store";
import { Skeleton } from "./components/ui";
import { LiveView } from "./views/live/LiveView";

// Live loads with the page; the other views come when first opened.
const TracesView = lazy(() => import("./views/traces/TracesView").then((m) => ({ default: m.TracesView })));
const WorkView = lazy(() => import("./views/work/WorkView").then((m) => ({ default: m.WorkView })));
const TaskView = lazy(() => import("./views/work/TaskView").then((m) => ({ default: m.TaskView })));
const ActivationView = lazy(() => import("./views/activation/ActivationView").then((m) => ({ default: m.ActivationView })));
const BrainView = lazy(() => import("./views/brain/BrainView").then((m) => ({ default: m.BrainView })));
const HealthView = lazy(() => import("./views/health/HealthView").then((m) => ({ default: m.HealthView })));
const SettingsView = lazy(() => import("./views/settings/SettingsView").then((m) => ({ default: m.SettingsView })));

function Later({ children }: { children: React.ReactNode }) {
  return <Suspense fallback={<Skeleton lines={6} className="p-10" />}>{children}</Suspense>;
}

function useRootStream() {
  useEffect(() => {
    // The stream opens with the home screen, the flights, and the conversation: no separate read.
    void hello();
    return openRootStream();
  }, []);
}

function useGlobalKeys() {
  const navigate = useNavigate();
  const location = useLocation();
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const board = useBoard.getState();
      const typing = e.target instanceof HTMLElement && (e.target.closest("input, textarea, select, [contenteditable]") !== null);
      if ((e.metaKey || e.ctrlKey) && e.key === "\\") {
        e.preventDefault();
        if (location.pathname !== "/") {
          navigate("/");
          board.drawerSend({ type: "showFlight" });
        } else board.drawerSend({ type: "toggle" });
        return;
      }
      // Esc belongs to whatever is open inside the page first (a picker, a dialog): those stop it.
      if (e.key === "Escape" && board.drawer.open && !e.defaultPrevented && !typing) {
        board.drawerSend({ type: "escape" });
        return;
      }
      const wantsComposer = ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") || (e.key === "/" && !typing);
      if (wantsComposer) {
        e.preventDefault();
        if (location.pathname !== "/") navigate("/");
        window.setTimeout(() => document.querySelector<HTMLTextAreaElement>("textarea[data-composer]")?.focus(), 30);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [navigate, location.pathname]);
}

/** The window's title carries how many things wait on the user: the count every badge shows. */
function useTitle() {
  const needs = useNeeds();
  useEffect(() => {
    document.title = needs ? `(${needs}) NyPi` : "NyPi";
  }, [needs]);
}

function Legacy() {
  const location = useLocation();
  const to = legacyRedirect(location.pathname, location.search);
  return <Navigate to={to ?? "/"} replace />;
}

/** Brain, whose address may still name a tab by an older id (`?tab=dmn`). */
function Brain() {
  const location = useLocation();
  const to = legacyRedirect(location.pathname, location.search);
  return to ? <Navigate to={to} replace /> : <BrainView />;
}

export function App() {
  useRootStream();
  useGlobalKeys();
  useTitle();
  return (
    <Routes>
      <Route element={<Shell />}>
        <Route index element={<LiveView />} />
        <Route path="traces" element={<Later><TracesView /></Later>} />
        <Route path="trace/:id" element={<Later><TracesView /></Later>} />
        <Route path="work" element={<Later><WorkView /></Later>} />
        <Route path="task/:id" element={<Later><TaskView /></Later>} />
        <Route path="activation/:id" element={<Later><ActivationView /></Later>} />
        <Route path="brain" element={<Later><Brain /></Later>} />
        <Route path="health" element={<Later><HealthView /></Later>} />
        <Route path="settings" element={<Later><SettingsView /></Later>} />
        {["chat", "vault", "notes", "principal", "activity", "devices", "system"].map((p) => (
          <Route key={p} path={p} element={<Legacy />} />
        ))}
        <Route path="*" element={<Navigate to="/" replace />} />
      </Route>
    </Routes>
  );
}
